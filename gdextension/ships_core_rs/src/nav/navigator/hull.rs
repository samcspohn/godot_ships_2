use godot::prelude::*;

use crate::nav::types::{clamp_f, normalize_angle, ShipParams};
use crate::ship::motion::{control, Helm};

/// Physics tick (project.godot physics_ticks_per_second).
pub const PHYSICS_DT: f32 = 1.0 / 12.0;
/// Project default linear damp, combined with the body's.
const WORLD_LINEAR_DAMP: f32 = 0.1;
/// ShipMovementV4 sets angular_damp 0.5 in REPLACE mode.
const ANGULAR_DAMP: f32 = 0.5;
const OUTLINE_STEPS: usize = 9;
const CONTACT_SLACK: f32 = 1.5;

// Interpolated SDF is not exactly 1-Lipschitz, hence the slack over the outline's half diagonal.
pub(crate) fn touch_reach(p: &ShipParams) -> f32 {
    CONTACT_SLACK * 0.5 * (p.ship_length * p.ship_length + p.ship_beam * p.ship_beam).sqrt()
}

/// Land distance at a point (m, negative on land) and its outward unit normal.
pub type Land<'a> = &'a dyn Fn(Vector2) -> (f32, Vector2);

/// Planar ShipMovementV4 + Godot rigid body step. Velocity is world-frame, so
/// the hull slides on its old course while it turns.
#[derive(Clone, Copy, Debug)]
pub struct Hull {
    pub pos: Vector2,
    pub vel: Vector2,
    pub heading: f32,
    pub yaw: f32,
    pub rudder: f32,
    pub power: f32,
}

impl Hull {
    #[inline]
    pub fn fwd(&self) -> Vector2 {
        let (s, c) = self.heading.sin_cos();
        Vector2::new(s, c)
    }

    #[inline]
    pub fn speed(&self) -> f32 {
        self.vel.dot(self.fwd())
    }

    pub fn step(&mut self, p: &ShipParams, cmd_rudder: f32, target_power: f32, dt: f32) {
        let fwd = self.fwd();
        self.advance_fwd(p, cmd_rudder, target_power, dt, &mut false, None, fwd);
    }

    /// The deepest point of the hull box's outline inside land: (from it to the hull centre, land normal).
    pub fn contact(&self, p: &ShipParams, land: Land) -> Option<(Vector2, Vector2)> {
        if land(self.pos).0 > touch_reach(p) {
            return None;
        }
        let mut best: Option<(f32, Vector2, Vector2)> = None;
        for q in self.outline(p) {
            let (d, n) = land(q);
            if -d > best.map_or(0.0, |b| b.0) {
                best = Some((-d, self.pos - (q - n * d), n));
            }
        }
        best.map(|b| (b.1, b.2))
    }

    /// Any of the hull box's outline in land; `centre_sdf` is the land distance at `pos`.
    pub fn touches(&self, p: &ShipParams, centre_sdf: f32, sdf: &dyn Fn(Vector2) -> f32) -> bool {
        centre_sdf <= touch_reach(p) && self.outline(p).any(|q| sdf(q) < 0.0)
    }

    fn outline(&self, p: &ShipParams) -> impl Iterator<Item = Vector2> {
        let (pos, f) = (self.pos, self.fwd());
        let r = Vector2::new(-f.y, f.x) * (p.ship_beam * 0.5);
        let len = p.ship_length;
        (0..OUTLINE_STEPS)
            .flat_map(move |k| {
                let along = pos + f * ((k as f32 / (OUTLINE_STEPS - 1) as f32 - 0.5) * len);
                [along + r, along - r]
            })
            .chain([pos + f * (len * 0.5), pos - f * (len * 0.5)])
    }

    /// `step` against land: contact stops motion into it, then ShipMotion's grounding (engine cut, drag, push off).
    pub fn step_land(&mut self, p: &ShipParams, cmd_rudder: f32, target_power: f32, dt: f32, grounded: &mut bool, land: Land) {
        let hit = self.contact(p, land);
        self.step_hit(p, cmd_rudder, target_power, dt, grounded, hit);
    }

    /// `step_land` with `contact` already taken.
    pub fn step_hit(&mut self, p: &ShipParams, cmd_rudder: f32, target_power: f32, dt: f32, grounded: &mut bool, hit: Option<(Vector2, Vector2)>) {
        let fwd = self.fwd();
        self.step_hit_fwd(p, cmd_rudder, target_power, dt, grounded, hit, fwd);
    }

    #[inline]
    pub fn step_hit_fwd(&mut self, p: &ShipParams, cmd_rudder: f32, target_power: f32, dt: f32, grounded: &mut bool, hit: Option<(Vector2, Vector2)>, fwd: Vector2) {
        if let Some((_, n)) = hit {
            self.vel -= n * self.vel.dot(n).min(0.0);
        }
        self.advance_fwd(p, cmd_rudder, target_power, dt, grounded, hit.map(|h| h.0), fwd);
    }

    #[inline]
    fn advance_fwd(&mut self, p: &ShipParams, cmd_rudder: f32, target_power: f32, dt: f32, grounded: &mut bool, away: Option<Vector2>, fwd: Vector2) {
        let mut helm = Helm { rudder: self.rudder, power: self.power, grounded: *grounded };
        let o = control(p, &mut helm, fwd, self.vel, cmd_rudder, target_power, away, dt);
        (self.rudder, self.power, *grounded) = (helm.rudder, helm.power, helm.grounded);
        if let Some(w) = o.yaw {
            self.yaw = w;
        }
        // Godot body integration: impulse now, then damp, forces, position.
        self.vel += o.kick;
        self.vel *= (1.0 - dt * (WORLD_LINEAR_DAMP + p.linear_drag * o.drag_mult)).max(0.0);
        self.yaw *= (1.0 - dt * ANGULAR_DAMP).max(0.0);
        self.vel += o.accel * dt;
        self.pos += self.vel * dt;
        self.heading = normalize_angle(self.heading + self.yaw * dt);
    }
}

/// Rudder that brings the bow onto `desired` with the least overshoot: full over
/// until the swing still to come while the rudder centres would carry it there.
#[inline]
pub fn rudder_to_heading(h: &Hull, p: &ShipParams, desired: f32, reverse: bool) -> f32 {
    rudder_to_heading_spd(h, p, desired, reverse, h.speed())
}

#[inline]
pub fn rudder_to_heading_spd(h: &Hull, p: &ShipParams, desired: f32, reverse: bool, spd: f32) -> f32 {
    let diff = normalize_angle(desired - h.heading);
    let drift = h.yaw * h.rudder.abs() * p.rudder_response_time;
    let eff = normalize_angle(desired - drift * 0.5 - h.heading);
    let mut rudder = if eff.abs() < 0.02 { 0.0 } else if eff > 0.0 { -1.0 } else { 1.0 };
    // Dead astern the side flips on noise; keep swinging the way the bow already is.
    const NEAR_PI_BAND: f32 = 0.09;
    if eff.abs() > std::f32::consts::PI - NEAR_PI_BAND && h.yaw.abs() > 0.001 {
        rudder = if h.yaw > 0.0 { -1.0 } else { 1.0 };
    }
    let lead = (h.yaw * p.rudder_response_time * 0.3).abs();
    if diff.abs() < lead {
        rudder *= diff.abs() / lead.max(0.01);
    }
    // Rudder authority follows the water over it, not the throttle order.
    let astern = if spd.abs() > 0.5 { spd < 0.0 } else { reverse };
    if astern {
        rudder = -rudder;
    }
    clamp_f(rudder, -1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> ShipParams {
        ShipParams {
            turning_circle_radius: 350.0,
            rudder_response_time: 16.0,
            acceleration_time: 40.0,
            max_speed: 43.0,
            turn_speed_loss: 0.4,
            linear_drag: 0.1,
            ..ShipParams::default()
        }
    }

    #[test]
    fn reaches_max_speed_straight() {
        let p = params();
        let mut h = Hull { pos: Vector2::ZERO, vel: Vector2::ZERO, heading: 0.0, yaw: 0.0, rudder: 0.0, power: 0.0 };
        for _ in 0..(12 * 200) {
            h.step(&p, 0.0, 1.0, PHYSICS_DT);
        }
        assert!((h.speed() - 43.0).abs() < 1.0, "{}", h.speed());
    }

    #[test]
    fn slides_while_turning() {
        let p = params();
        let mut h = Hull { pos: Vector2::ZERO, vel: Vector2::new(0.0, 43.0), heading: 0.0, yaw: 0.0, rudder: 1.0, power: 1.0 };
        for _ in 0..(12 * 10) {
            h.step(&p, 1.0, 1.0, PHYSICS_DT);
        }
        let course = h.vel.x.atan2(h.vel.y);
        assert!(normalize_angle(course - h.heading).abs() > 0.05);
    }
}


