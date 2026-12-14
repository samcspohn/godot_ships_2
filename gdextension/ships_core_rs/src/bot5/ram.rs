//! Last leg into cover by ramming the island: contact stops the hull dead (ShipMotion grounding, no damage) where water
//! braking needs hundreds of metres, and the hull rests bow-on against the rock, inside the navigator's land clearance.
use godot::prelude::*;

use crate::nav::navigator::hull::{rudder_to_heading, Hull, Land, PHYSICS_DT};
use crate::nav::types::ShipParams;

/// A cover station this close to land gets a ram point.
pub const NEAR_M: f32 = 400.0;
/// The leg starts this close to the coast point.
pub const RANGE_M: f32 = 2500.0;
/// First contact this close to the coast point counts as arriving; SHIPS_BOT5_RAM_HIT_TOL overrides (A/B).
pub fn hit_tol() -> f32 {
    static TOL: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *TOL.get_or_init(|| std::env::var("SHIPS_BOT5_RAM_HIT_TOL").ok().and_then(|v| v.parse().ok()).unwrap_or(60.0))
}
/// Rest pose: bow this far off the rock after the push-off.
const REST_GAP_M: f32 = 5.0;
const MAX_S: f32 = 150.0;
const LEVELS: [i32; 3] = [4, 3, 2];
/// Against the rock: keeps the bow pressed so it parks within a few metres.
pub const HOLD_LEVEL: i32 = 1;

#[derive(Clone, Copy, Debug)]
pub struct Ram {
    pub coast: Vector2,
    pub rest: Vector2,
}

pub fn point(station: Vector2, length: f32, land: Land) -> Option<Ram> {
    let (d, n) = land(station);
    if !(d > 0.0 && d <= NEAR_M) || n.length_squared() < 0.5 {
        return None;
    }
    let coast = station - n * d;
    Some(Ram { coast, rest: coast + n * (length * 0.5 + REST_GAP_M) })
}

/// Already against the rock at the coast point.
pub fn pressed(h: &Hull, p: &ShipParams, coast: Vector2, land: Land) -> bool {
    h.contact(p, land).is_some_and(|(back, _)| (h.pos - back).distance_to(coast) <= hit_tol())
}

/// Fastest engine level whose bow-on run at the coast point first touches land there: (level, seconds to contact).
pub fn level(h0: Hull, p: &ShipParams, grounded: bool, coast: Vector2, land: Land) -> Option<(i32, f32)> {
    LEVELS.iter().find_map(|&lv| {
        let (mut h, mut g, mut t) = (h0, grounded, 0.0);
        while t < MAX_S {
            let hit = h.contact(p, land);
            if let Some((back, _)) = hit {
                return ((h.pos - back).distance_to(coast) <= hit_tol()).then_some((lv, t));
            }
            let to = coast - h.pos;
            h.step_hit(p, rudder_to_heading(&h, p, to.x.atan2(to.y), false), lv as f32 / 4.0, PHYSICS_DT, &mut g, hit);
            t += PHYSICS_DT;
        }
        None
    })
}

/// Metres a water stop from full ahead needs at full reverse: what a ram saves over a station in open water.
pub fn brake_m(p: &ShipParams) -> f32 {
    let mut h = Hull { pos: Vector2::ZERO, vel: Vector2::new(0.0, p.max_speed), heading: 0.0, yaw: 0.0, rudder: 0.0, power: 1.0 };
    let mut t = 0.0;
    while h.vel.length() > 1.0 && t < MAX_S {
        h.step(p, 0.0, -0.5, PHYSICS_DT);
        t += PHYSICS_DT;
    }
    h.pos.length()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> ShipParams {
        ShipParams { turning_circle_radius: 650.0, rudder_response_time: 8.0, acceleration_time: 30.0, max_speed: 44.0,
            turn_speed_loss: 0.4, linear_drag: 0.1, ship_length: 190.0, ship_beam: 20.0, ..ShipParams::default() }
    }

    /// Land is z < -1000.
    fn wall(q: Vector2) -> (f32, Vector2) {
        (q.y + 1000.0, Vector2::new(0.0, 1.0))
    }

    #[test]
    fn rams_the_coast_point_at_full_speed() {
        let h0 = Hull { pos: Vector2::new(300.0, 0.0), vel: Vector2::new(0.0, -30.0), heading: std::f32::consts::PI, yaw: 0.0, rudder: 0.0, power: 1.0 };
        let r = point(Vector2::new(0.0, -800.0), 190.0, &wall).unwrap();
        assert!(r.coast.distance_to(Vector2::new(0.0, -1000.0)) < 1.0);
        let (lv, t) = level(h0, &params(), false, r.coast, &wall).unwrap();
        assert_eq!(lv, 4);
        assert!(t > 10.0 && t < 60.0, "{t}");
    }

    #[test]
    fn full_ahead_needs_hundreds_of_metres_to_stop() {
        let b = brake_m(&params());
        assert!(b > 300.0 && b < 3000.0, "{b}");
    }

    #[test]
    fn refuses_a_run_that_hits_land_first() {
        let land = |q: Vector2| {
            let (d, n) = wall(q);
            let spit = q.distance_to(Vector2::new(0.0, -500.0)) - 150.0;
            if spit < d { (spit, (q - Vector2::new(0.0, -500.0)).normalized()) } else { (d, n) }
        };
        let h0 = Hull { pos: Vector2::ZERO, vel: Vector2::ZERO, heading: std::f32::consts::PI, yaw: 0.0, rudder: 0.0, power: 0.0 };
        assert!(level(h0, &params(), false, Vector2::new(0.0, -1000.0), &land).is_none());
    }
}
