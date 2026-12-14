//! Ship helm, engine, turn and land-contact model shared by ShipMovementV4 (Godot integrates the forces) and the
//! navigator's `Hull` (integrates them like Godot's rigid body).
use godot::prelude::*;

use crate::nav::types::{clamp_f, lerp_f, move_toward_f, ShipParams};

pub const THRUST_GAIN: f32 = 0.2;
pub const GROUND_DRAG: f32 = 50.0;
pub const CONTACT_KICK: f32 = 3.0;
const GROUND_BLEED: f32 = 0.5;
const BOW_PIVOT_LOW: f32 = 0.95;
const BOW_PIVOT_HIGH: f32 = 1.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Helm {
    pub rudder: f32,
    pub power: f32,
    pub grounded: bool,
}

/// One tick's output: set yaw rate (when turning), planar acceleration, body damp multiplier, velocity kick off land.
#[derive(Clone, Copy, Debug)]
pub struct Push {
    pub yaw: Option<f32>,
    pub accel: Vector2,
    pub drag_mult: f32,
    pub kick: Vector2,
}

/// `fwd`: planar bow direction; `away`: from the land contact toward the hull while touching land.
pub fn control(p: &ShipParams, h: &mut Helm, fwd: Vector2, vel: Vector2, cmd_rudder: f32, target_power: f32, away: Option<Vector2>, dt: f32) -> Push {
    let mut kick = Vector2::ZERO;
    match away {
        Some(a) => {
            if !h.grounded {
                h.power = 0.0;
            }
            h.grounded = true;
            kick = a.normalized_or_zero() * CONTACT_KICK;
        }
        None => h.grounded = false,
    }
    let max = p.max_speed.max(0.1);
    h.rudder = if p.rudder_response_time > 0.001 { move_toward_f(h.rudder, cmd_rudder, dt / p.rudder_response_time) } else { cmd_rudder };
    let right = Vector2::new(-fwd.y, fwd.x);
    let cs = clamp_f(vel.dot(fwd), -max, max);
    // Thrust that drives off the land builds at the normal rate.
    if h.grounded && !away.is_some_and(|a| fwd.dot(a) * target_power > 0.0) {
        h.power = move_toward_f(h.power, 0.0, dt * GROUND_BLEED);
    }
    let ar = h.rudder.abs();
    let mut speed_ratio = clamp_f(cs.abs() / max, 0.0, 1.0);
    let (mut yaw, mut turn_drag, mut accel) = (None, 1.0, Vector2::ZERO);
    if ar > 0.01 && cs.abs() > 1.0 {
        speed_ratio = clamp_f(cs.abs() / (max * (1.0 - ar * p.turn_speed_loss)), 0.0, 1.0);
        let radius = p.turning_circle_radius * lerp_f(p.turn_tightening, 1.0, speed_ratio);
        let w = cs / radius.max(1.0) * -h.rudder;
        let ds = clamp_f(cs.abs() / max, 0.0, 1.0);
        let target_lat = w * p.ship_length * 0.5 * lerp_f(BOW_PIVOT_LOW, BOW_PIVOT_HIGH, ds) * ds;
        accel += right * ((target_lat - vel.dot(right)) / p.rudder_response_time.max(0.01));
        turn_drag = 1.0 + p.turn_speed_loss * ar * 1.5;
        yaw = Some(w);
    }
    let rudder_loss = if target_power > h.power { 1.0 - ar * p.turn_speed_loss } else { 1.0 + ar * p.turn_speed_loss * speed_ratio };
    h.power = move_toward_f(h.power, target_power, dt / p.acceleration_time.max(0.1) * rudder_loss);
    accel += fwd * (h.power * max * THRUST_GAIN);
    Push { yaw, accel, drag_mult: turn_drag * if h.grounded { GROUND_DRAG } else { 1.0 }, kick }
}

/// [max_speed, turning_circle_radius, rudder_response_time, acceleration_time, turn_speed_loss, turn_tightening,
/// ship_length, linear_drag, ship_beam]
pub fn params_from(a: &PackedFloat32Array) -> ShipParams {
    let g = |i: usize| a.get(i).unwrap_or(0.0);
    ShipParams {
        max_speed: g(0), turning_circle_radius: g(1), rudder_response_time: g(2), acceleration_time: g(3),
        turn_speed_loss: g(4), turn_tightening: g(5), ship_length: g(6), linear_drag: g(7), ship_beam: g(8), ..ShipParams::default()
    }
}

#[derive(GodotClass)]
#[class(base = RefCounted, init)]
pub struct ShipMotion {}

#[godot_api]
impl ShipMotion {
    /// helm (rudder, power, grounded 0/1) → [rudder, power, grounded, yaw set 0/1, yaw, ax, az, drag mult, kick x, kick z]
    #[func]
    fn step(params: PackedFloat32Array, helm: Vector3, fwd: Vector2, vel: Vector2, cmd_rudder: f32, target_power: f32,
            touching: bool, away: Vector2, dt: f32) -> PackedFloat32Array {
        let p = params_from(&params);
        let mut h = Helm { rudder: helm.x, power: helm.y, grounded: helm.z > 0.5 };
        let o = control(&p, &mut h, fwd, vel, cmd_rudder, target_power, touching.then_some(away), dt);
        PackedFloat32Array::from(&[h.rudder, h.power, h.grounded as u8 as f32, o.yaw.is_some() as u8 as f32, o.yaw.unwrap_or(0.0),
            o.accel.x, o.accel.y, o.drag_mult, o.kick.x, o.kick.y][..])
    }

    /// Navigator prediction of a helm script: start [x, z, vx, vz, heading, yaw, rudder, power], inputs (rudder, power)
    /// per tick, optional land wall [cx, cz, nx, nz, half depth] → (x, z, heading, speed, grounded) per tick.
    #[func]
    fn simulate(params: PackedFloat32Array, start: PackedFloat32Array, inputs: PackedFloat32Array, wall: PackedFloat32Array, dt: f32) -> PackedFloat32Array {
        let p = params_from(&params);
        let s = |i: usize| start.get(i).unwrap_or(0.0);
        let mut h = crate::nav::navigator::hull::Hull {
            pos: Vector2::new(s(0), s(1)), vel: Vector2::new(s(2), s(3)), heading: s(4), yaw: s(5), rudder: s(6), power: s(7) };
        let w = |i: usize| wall.get(i).unwrap_or(0.0);
        let (c, n) = (Vector2::new(w(0), w(1)), Vector2::new(w(2), w(3)));
        let land = |q: Vector2| if wall.len() >= 5 { ((q - c).dot(n) - w(4), n) } else { (f32::INFINITY, Vector2::ZERO) };
        let mut grounded = false;
        let n_in = inputs.len() / 2;
        let mut out = Vec::with_capacity(n_in * 5);
        for i in 0..n_in {
            h.step_land(&p, inputs[2 * i], inputs[2 * i + 1], dt, &mut grounded, &land);
            out.extend_from_slice(&[h.pos.x, h.pos.y, h.heading, h.speed(), grounded as u8 as f32]);
        }
        PackedFloat32Array::from(&out[..])
    }
}
