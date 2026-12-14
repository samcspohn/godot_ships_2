use godot::prelude::*;
use std::f64::consts::PI;

use super::hull::{rudder_to_heading, Hull};
use super::rollout::sense_rudder;
use super::search::{Goal, SearchCtx};
use super::{
    ShipNavigator, SteerCache, SteeringChoice, ThreatEval, DODGE_COMMITMENT_BIAS, DODGE_COMMITMENT_DURATION,
    PARKED_SPEED_THRESHOLD, SOFT_TERRAIN_PENALTY, TORPEDO_VIRTUAL_CALIBER,
};
use crate::nav::types::{angle_difference, clamp_f, lerp_f, move_toward_f, normalize_angle, ArcPoint, DynamicObstacle};

/// A cached plan is searched again after this long, or once the hull leaves its arc by STEER_REUSE_DRIFT_M / _RAD.
const STEER_REUSE_MAX_S: f32 = 1.0;
const STEER_REUSE_DRIFT_M: f32 = 10.0;
const STEER_REUSE_DRIFT_RAD: f32 = 0.05;
const STEER_REUSE_TARGET_M: f32 = 25.0;

/// Seconds added to a reverse arc the behaviour forbade: still a way out when every ahead arc is blocked.
pub(crate) const FORBID_REVERSE_PENALTY_S: f32 = 120.0;
/// Charged for reversing the engine order, so near-equal plans do not alternate ahead and astern.
pub(crate) const THROTTLE_FLIP_PENALTY_S: f32 = 4.0;
/// Inside the commitment window only running aground everywhere else reverses the engines.
pub(crate) const ENGINE_COMMIT_PENALTY_S: f32 = 120.0;
const REVERSE_EXTRA_HOLD_S: f32 = 8.0;
/// Hold value meaning: no held command, the follower steers from the start.
const FOLLOW_NOW: f32 = -1.0;
/// Candidate list only: it lacks the search's first-command output and commitment, so near-equal ram candidates flip.
const RAM_TIER_S: f32 = 1000.0;
/// Floor of the charge for putting the rudder over the other way (its travel time): with the goal astern both sides score alike.
pub(crate) const RUDDER_FLIP_PENALTY_S: f32 = 3.0;

impl ShipNavigator {
    /// Torpedo hits along an arc; shells are stance's business.
    pub(crate) fn score_arc_torpedo_threat(&self, arc: &[ArcPoint], end_speed: f32) -> ThreatEval {
        let mut result = ThreatEval::default();
        if arc.len() < 2 {
            return result;
        }

        // Ship half-extents for OBB test
        let hsl = self.params.ship_length * 0.5; // half-length (bow/stern)
        let hsb = self.params.ship_beam * 0.5; // half-beam (port/starboard)

        // =========================================================
        // TORPEDOES - swept test
        //
        // Between consecutive samples the torpedo's path in the ship's frame is
        // treated as a segment and clipped against the hull box grown by the
        // torpedo's radius. Point samples seconds apart missed nearly every
        // torpedo crossing the beam. Past the arc the ship runs on along its last
        // heading while its speed ramps toward `end_speed`, so a throttle chop
        // that lets a spread pass ahead is credited.
        // =========================================================
        const MAX_EXT_TIME: f32 = 90.0;
        const EXT_DT: f32 = 0.5;
        let last = *arc.last().unwrap();
        let horizon = MAX_EXT_TIME.max(last.time) + EXT_DT;
        // 1.5x: hull speed briefly overshoots max_speed in the model.
        let ship_run = 1.5 * self.params.max_speed.abs() * horizon + hsl + hsb;
        let torps: Vec<&DynamicObstacle> = self
            .obstacles
            .values()
            .filter(|o| {
                let v = o.velocity.length();
                o.is_torpedo() && v >= 1.0 && (o.position - arc[0].position).length() <= v * horizon + ship_run + 2.0 * o.radius
            })
            .collect();
        if torps.is_empty() {
            return result;
        }
        let cal_weight = (TORPEDO_VIRTUAL_CALIBER * TORPEDO_VIRTUAL_CALIBER) / (200.0 * 200.0);
        let speed_rate = self.params.max_speed / self.params.acceleration_time.max(0.1);
        // Arc points are seconds apart; one segment in the turning frame sweeps a receding torpedo back across the hull.
        // (position, sin heading, cos heading, time)
        let mut track: Vec<(Vector2, f32, f32, f32)> = Vec::with_capacity(2 * (horizon / EXT_DT) as usize + arc.len());
        track.push((arc[0].position, arc[0].heading.sin(), arc[0].heading.cos(), arc[0].time));
        for w in arc.windows(2) {
            let (a, b) = (w[0], w[1]);
            let n = ((b.time - a.time) / EXT_DT).ceil().max(1.0) as usize;
            let dh = angle_difference(a.heading, b.heading);
            for j in 1..=n {
                let s = j as f32 / n as f32;
                let h = normalize_angle(a.heading + dh * s);
                track.push((a.position.lerp(b.position, s), h.sin(), h.cos(), lerp_f(a.time, b.time, s)));
            }
        }
        let (fx, fz) = (last.heading.sin(), last.heading.cos());
        let (mut pos, mut speed, mut t) = (last.position, last.speed, last.time);
        while t < MAX_EXT_TIME {
            speed = move_toward_f(speed, end_speed, EXT_DT * speed_rate);
            pos += Vector2::new(fx, fz) * speed * EXT_DT;
            t += EXT_DT;
            track.push((pos, fx, fz, t));
        }
        let local = |torp: &DynamicObstacle, (p, fx, fz, t): (Vector2, f32, f32, f32)| -> Vector2 {
            let rel = torp.position + torp.velocity * t - p;
            Vector2::new(rel.x * fx + rel.y * fz, rel.x * fz - rel.y * fx)
        };
        for obs in torps {
            let (hx, hy) = (hsl + obs.radius, hsb + obs.radius);
            let mut prev = local(obs, track[0]);
            if prev.x.abs() <= hx && prev.y.abs() <= hy {
                continue;
            }
            for k in 1..track.len() {
                let cur = local(obs, track[k]);
                if let Some(f) = segment_enters_box(prev, cur, hx, hy) {
                    let hit = track[k - 1].3 + f * (track[k].3 - track[k - 1].3);
                    result.torpedo_score += cal_weight;
                    result.torpedo_time = result.torpedo_time.min(hit);
                    break;
                }
                prev = cur;
            }
        }

        result
    }

    /// Mean travel direction of the torpedoes that will reach us, nearest weighted most.
    fn torpedo_track(&self) -> Option<Vector2> {
        let mut sum = Vector2::ZERO;
        for o in self.obstacles.values().filter(|o| o.is_torpedo()) {
            let speed = o.velocity.length();
            let to_us = self.state.position - o.position;
            if speed < 1.0 || o.velocity.dot(to_us) <= 0.0 {
                continue;
            }
            sum += o.velocity / speed / (1.0 + to_us.length() / 1000.0);
        }
        (sum.length() > 1e-3).then(|| sum.normalized())
    }

    pub(crate) fn select_best_steering(
        &mut self,
        desired_rudder: f32,
        desired_throttle: i32,
    ) -> SteeringChoice {
        let cache = self.steer_cache.take();
        let mut result = SteeringChoice {
            rudder: desired_rudder,
            throttle: desired_throttle,
            collision_imminent: false,
            scored: false,
        };

        let mut steering_candidates_total: i32 = 0;
        let mut steering_candidates_simulated: i32 = 0;
        let mut steering_terrain_rejects: i32 = 0;
        let mut steering_short_arc_rejects: i32 = 0;
        let mut steering_arc_points_simulated: i32 = 0;

        let mut hard_clearance = self.get_ship_clearance();
        let soft_clearance = self.get_soft_clearance();
        let lookahead = self.get_lookahead_distance();

        // Compute current SDF once - reused for adaptive clearance, fast-exit,
        // and soft-terrain penalty tracking inside the candidate loop.
        let sdf_here: f32 = match self.map.as_ref() {
            Some(map) => {
                let mb = map.bind();
                if mb.is_built() {
                    mb.get_distance_impl(self.state.position.x, self.state.position.y)
                } else {
                    f32::INFINITY
                }
            }
            None => f32::INFINITY,
        };

        // --- Adaptive clearance: halve when close to land ---
        // When the SDF at the ship's position is below 1.5x hard clearance the ship
        // is entering a tight region.  Halving the simulated clearance lets the
        // planner find arcs through the passage instead of disqualifying every
        // candidate and oscillating in place.
        if sdf_here < hard_clearance {
            hard_clearance *= 0.5;
        } else if sdf_here < hard_clearance * 1.5 {
            hard_clearance *= 0.75;
        }

        // --- Parked-ship filter ---
        self.skip_ship_obstacles =
            self.state.current_speed.abs() < PARKED_SPEED_THRESHOLD && desired_throttle == 0;
        self.refresh_ships();

        // --- Fast early-exit: skip when clearly safe and no threats at all ---
        // Threshold: sdf > lookahead + hard_clearance means no arc of length
        // 'lookahead' can possibly reach the hard-clearance zone.
        // (Using soft_clearance here would make the threshold enormous for large
        // ships - e.g. 1530 m for a battleship - forcing full simulation even in
        // open water hundreds of metres from land.)
        let terrain_safe = sdf_here > lookahead + hard_clearance;

        // Torpedoes only: ships come from the registry (steer_around_ships).
        // 90 s of torpedo travel so the ship begins dodging well before impact.
        let torpedo_near = self.obstacles.values().any(|o| {
            o.is_torpedo() && (o.position - self.state.position).length() < o.velocity.length() * 90.0 + self.params.ship_length
        });

        if !torpedo_near {
            if let Some((choice, arc, mut inputs)) = self.steer_around_ships(desired_throttle, hard_clearance) {
                inputs.end_t = arc.last().map_or(0.0, |p| p.time);
                self.winning_arc = arc;
                self.winning_arc_inputs = inputs;
                self.steer_why = "ships";
                return choice;
            }
        }

        if terrain_safe && !torpedo_near {
            self.steer_why = "safe";
            let fast_path_lookahead = self.params.turning_circle_radius * 1.5;
            self.set_winning_arc(
                self.predict_arc_internal(desired_rudder, desired_throttle, fast_path_lookahead), desired_rudder, desired_throttle);
            self.perf_last_steering_candidates_total = 1;
            self.perf_last_steering_candidates_simulated = 1;
            self.perf_last_steering_terrain_rejects = 0;
            self.perf_last_steering_short_arc_rejects = 0;
            self.perf_last_steering_arc_points_simulated = self.winning_arc.len() as i32;
            return result;
        }

        // --- Determine waypoint target ---
        let mut wp_target = self.target.position;
        if self.path_valid && self.current_wp_index < self.current_path.waypoints.len() as i32 {
            wp_target = self.current_path.waypoints[self.current_wp_index as usize];
        }

        // wp_is_virtual: score by heading alignment only when the ship is truly
        // AT the steering target (within arrived_radius ~= 2 x ship_beam).
        // Using TCR or path_exhausted as the trigger caused heading-only scoring
        // when the destination was still far away and perpendicular, making
        // reverse candidates (half the turn-around time of a forward circle)
        // beat correct forward turns.
        let mut wp_is_virtual = false;
        {
            let arrived_r = self.target.hold_radius.max(self.params.ship_beam * 2.0);
            if self.state.position.distance_to(wp_target) < arrived_r {
                wp_is_virtual = true;
            }
        }

        // --- Ship forward vector (used for obstacle hitter check) ---
        let our_fwd = Vector2::new(self.state.heading.sin(), self.state.heading.cos());

        // --- Build candidate list ---
        struct Candidate {
            rudder: f32,
            throttle: i32,
            /// Hold the rudder until the bow bears on this point instead of the waypoint.
            aim: Option<Vector2>,
            /// Seconds the command is held past bow-on before the follower takes over.
            hold: f32,
        }

        // Any torpedo in the obstacle set puts the candidate list into override
        // shape.  Cheap superset of "a torpedo actually threatens an arc" -- the
        // real test needs the simulated arcs, which do not exist yet.
        let torpedoes_present = self.obstacles.values().any(|o| o.is_torpedo());

        self.steer_why = "other";
        self.steer_costs = (f32::INFINITY, f32::INFINITY);
        self.steer_rejects = (0, 0);
        if let Some(c) = cache.filter(|c| !torpedoes_present && !wp_is_virtual && self.plan_still_holds(c, desired_throttle, wp_target)) {
            let mut choice = c.choice;
            choice.rudder = sense_rudder(self.state.current_speed, choice.throttle, choice.rudder);
            if self.steer_clock - c.at >= c.commit_t {
                let bow_at = c.aim.unwrap_or(wp_target);
                let d = bow_at - self.state.position;
                let astern = c.follow_throttle < 0;
                let bow = if astern { normalize_angle(d.x.atan2(d.y) + PI as f32) } else { d.x.atan2(d.y) };
                choice.rudder = rudder_to_heading(&self.hull_now(), &self.params, bow, astern);
                choice.throttle = c.follow_throttle;
            }
            self.steer_cache = Some(c);
            self.steer_why = "cached";
            self.perf_last_steering_candidates_simulated = 0;
            return choice;
        }

        let rudder_offsets: [f32; 7] = [0.0, 0.3, -0.3, 0.6, -0.6, -1.0, 1.0];
        // Include all 7 offsets (+-0.3, +-0.6, +-1.0) so the ship can execute hard
        // full-rudder turns to dodge torpedoes - previously only +-0.3 were tried.
        let mut candidates: Vec<Candidate> = Vec::new();
        {
            let mut add = |r: f32, t: i32, aim: Option<Vector2>, hold: f32| {
                let r = clamp_f(r, -1.0, 1.0);
                if candidates
                    .iter()
                    .any(|c| (c.rudder - r).abs() < 0.05 && c.throttle == t && c.aim == aim && c.hold == hold)
                {
                    return;
                }
                candidates.push(Candidate { rudder: r, throttle: t, aim, hold });
            };

            for &off in rudder_offsets.iter() {
                add(desired_rudder + off, desired_throttle, None, 0.0);
            }
            if !wp_is_virtual {
                add(desired_rudder, desired_throttle, None, FOLLOW_NOW);
            }

            if desired_rudder.abs() > 0.15 {
                add(if desired_rudder > 0.0 { -1.0 } else { 1.0 }, desired_throttle, None, 0.0);
            }

            for r in [0.0, -0.3, 0.3, -0.6, 0.6, -1.0, 1.0] {
                add(r, -1, None, 0.0);
                // Backing out of a bight has to clear the slide the ship keeps when it goes ahead again.
                if !wp_is_virtual {
                    add(r, -1, None, REVERSE_EXTRA_HOLD_S);
                }
            }

            // Outrunning or combing a spread is frequently a FULL AHEAD
            // manoeuvre, and the offsets above only ever sample the throttle the
            // navigator already wanted (plus reverse).  Without these the
            // override could not choose speed at all.
            if torpedoes_present && desired_throttle < 4 {
                for &off in rudder_offsets.iter() {
                    add(desired_rudder + off, 4, None, 0.0);
                }
            }
            if torpedoes_present {
                // Letting a wall pass ahead, and combing a spread: turn onto its
                // track (bow in or stern out) and hold, at speed or slowed.
                for &t in &[0, 2] {
                    for &r in &[desired_rudder, 0.0, 0.6, -0.6] {
                        add(r, t, None, 0.0);
                    }
                }
                if let Some(track) = self.torpedo_track() {
                    for dir in [track, -track] {
                        let h = dir.x.atan2(dir.y);
                        let turn = -angle_difference(self.state.heading, h).signum();
                        let aim = Some(self.state.position + dir * 20000.0);
                        for &t in &[desired_throttle.max(2), 4, 2] {
                            add(turn, t, aim, 0.0);
                            add(turn * 0.6, t, aim, 0.0);
                        }
                    }
                }
            }
        }

        let n_candidates = candidates.len();
        steering_candidates_total = n_candidates as i32;

        // --- Simulation parameters ---
        let turn_circumference = 2.0f32 * (PI as f32) * self.params.turning_circle_radius;
        let sim_lookahead = turn_circumference.max(lookahead * 2.0);
        let sim_max_time: f32 = 120.0;
        const HEADING_ALIGN_THRESH: f32 = 0.087; // ~5 degrees

        let route: Vec<Vector2> = if self.path_valid && self.current_wp_index < self.current_path.waypoints.len() as i32 {
            self.current_path.waypoints[self.current_wp_index as usize..].to_vec()
        } else {
            vec![self.target.position]
        };
        let follow_throttle = if desired_throttle == 0 { 1 } else { desired_throttle };
        let goal = if torpedoes_present || self.search_off {
            None
        } else if self.target.heading_weight > 0.5 {
            self.search_heading.then_some(Goal::Heading(self.target.heading))
        } else if wp_is_virtual && desired_throttle == 0 {
            self.search_heading.then_some(Goal::Stop)
        } else {
            Some(Goal::Route)
        };
        self.steer_goal = match (goal, torpedoes_present) {
            (_, true) => "torp",
            (Some(Goal::Heading(_)), _) => "heading",
            (Some(Goal::Stop), _) => "stop",
            (Some(Goal::Route), _) => "route",
            (None, _) if self.target.heading_weight > 0.5 => "heading_old",
            (None, _) if self.search_off && !(wp_is_virtual && desired_throttle == 0) => "route_old",
            (None, _) => "stop_old",
        };
        if let Some(goal) = goal {
            let c = SearchCtx { goal, route: &route, ahead_throttle: follow_throttle.max(1), order: desired_throttle, soft_clearance, hard_clearance, sdf_here };
            if let Some(choice) = self.steer_by_search(&c, desired_rudder, desired_throttle, wp_target) {
                return choice;
            }
        }
        let mut blocked: Option<(usize, f32, f32, Vec<ArcPoint>)> = None;

        // --- Heading-weight mode (normal path only) ---
        let has_heading_weight = self.target.heading_weight > 0.001;
        let mut heading_vp = Vector2::ZERO;
        if has_heading_weight {
            let th = self.target.heading;
            heading_vp = self.state.position + Vector2::new(th.sin(), th.cos()) * 10000.0;
        }

        // =========================================================
        // Two-pass scoring storage
        //   nav_score = pure navigation cost (no threat penalty)
        //   threats   = torpedo hits (dimensionless)
        // =========================================================
        struct PassEntry {
            rudder: f32,
            throttle: i32,
            nav_score: f32,
            threats: ThreatEval,
            any_obs_collision: bool,
            rollout: Option<(Vec<ArcPoint>, f32, f32)>,
            cand: usize,
        }
        const MAX_PASS_ENTRIES: usize = 48;
        let mut pass_data: Vec<PassEntry> = Vec::new();
        let mut any_collision = false;

        // =========================================================
        // Per-candidate scoring loop
        // =========================================================
        for i in 0..n_candidates {
            let (cand_rudder, cand_throttle) = (candidates[i].rudder, candidates[i].throttle);
            if wp_is_virtual {
                // ---- At-destination: score by heading alignment time ----
                // predict_arc_internal gives a free-running arc not tied to a waypoint
                // arrival condition, avoiding the symmetric-scoring tie that the old
                // virtual-waypoint approach produced.
                let arc = match candidates[i].aim {
                    Some(aim) => self.predict_arc_to_heading(cand_rudder, cand_throttle, aim, sim_lookahead, sim_max_time, false),
                    None => self.predict_arc_internal(cand_rudder, cand_throttle, sim_lookahead),
                };
                if arc.len() < 2 {
                    steering_short_arc_rejects += 1;
                    continue;
                }
                steering_candidates_simulated += 1;
                steering_arc_points_simulated += arc.len() as i32;

                // Terrain: check arc points up to the immediate stroke horizon.
                // At destination the ship executes short strokes and re-evaluates
                // every frame, so checking the full 3700+ m arc would falsely block
                // forward candidates that clip terrain only far into a circular arc
                // they will never complete.  Cap the check at 'lookahead' of cumulative
                // arc distance - enough to detect truly imminent terrain without
                // penalising multi-point turns near the coastline.
                let mut terrain_blocked = false;
                let mut soft_min_sdf = f32::INFINITY;
                if let Some(map) = self.map.as_ref() {
                    let mb = map.bind();
                    if mb.is_built() {
                        let mut arc_dist = 0.0f32;
                        let mut prev = arc[0].position;
                        let sdf_at = |q: Vector2| mb.get_distance_impl(q.x, q.y);
                        let ground_at = |q: Vector2| mb.hull_ground(self.draft, q.x, q.y);
                        let touches = |pt: &ArcPoint| {
                            Hull { pos: pt.position, vel: Vector2::ZERO, heading: pt.heading, yaw: 0.0, rudder: 0.0, power: 0.0 }
                                .touches(&self.params, ground_at(pt.position), &ground_at)
                        };
                        let mut start_touch = touches(&arc[0]);
                        for pt in &arc {
                            arc_dist += pt.position.distance_to(prev);
                            prev = pt.position;
                            if arc_dist > lookahead {
                                break; // beyond immediate re-eval horizon
                            }
                            let sdf = sdf_at(pt.position);
                            let touch = touches(pt);
                            start_touch &= touch;
                            if sdf < hard_clearance || touch && !start_touch {
                                terrain_blocked = true;
                                break;
                            }
                            if sdf < soft_clearance && sdf < soft_min_sdf {
                                soft_min_sdf = sdf;
                            }
                        }
                    }
                }
                if terrain_blocked {
                    steering_terrain_rejects += 1;
                    continue;
                }

                // Nav score: time until the bow aligns with target.heading. Stance's heading is always the bow's,
                // astern too (rudder_to_heading reads it so); without one, a reverse candidate is held to
                // bow + pi - the direction the ship will present when it switches back to forward drive.
                let hold_h = if has_heading_weight { self.target.heading } else { self.state.heading };
                let effective_target_h = if cand_throttle < 0 && !has_heading_weight {
                    normalize_angle(hold_h + (PI as f32))
                } else {
                    hold_h
                };
                let mut nav_score = f32::INFINITY;
                for pt in arc.iter() {
                    if angle_difference(pt.heading, effective_target_h).abs() < HEADING_ALIGN_THRESH {
                        nav_score = pt.time;
                        break;
                    }
                }
                if nav_score == f32::INFINITY {
                    // Did not align within arc - penalise by residual heading error
                    let h_err = angle_difference(arc.last().unwrap().heading, effective_target_h).abs();
                    nav_score = arc.last().unwrap().time + (h_err / (PI as f32)) * 60.0;
                }

                // Obstacle collision penalty (part of nav cost)
                let mut obs_col = false;
                let obs_info = self.check_arc_obstacles_detailed(&arc);
                if obs_info.has_collision && !obs_info.is_torpedo {
                    let to_obs = obs_info.obstacle_position - self.state.position;
                    if to_obs.length() > 0.1 && our_fwd.dot(to_obs.normalized()) > 0.3 {
                        let urgency = (10.0 / obs_info.time_to_collision.max(1.0)).min(1.0);
                        nav_score += urgency * 60.0;
                        obs_col = true;
                    }
                }

                let threats = self.score_arc_torpedo_threat(&arc, self.throttle_to_speed(cand_throttle));

                // Soft terrain penalty: prefer arcs that stay outside soft_clearance
                // when the ship is currently outside it.  When already inside
                // (e.g. spawned near terrain), all arcs share the same starting
                // position so suppress the penalty to avoid non-discriminating inflation.
                if sdf_here >= soft_clearance && soft_min_sdf < soft_clearance {
                    let pen_t = 1.0
                        - clamp_f(
                            (soft_min_sdf - hard_clearance) / (soft_clearance - hard_clearance).max(1.0),
                            0.0,
                            1.0,
                        );
                    nav_score += pen_t * SOFT_TERRAIN_PENALTY;
                }

                if pass_data.len() < MAX_PASS_ENTRIES {
                    pass_data.push(PassEntry {
                        rudder: cand_rudder,
                        throttle: cand_throttle,
                        nav_score,
                        threats,
                        any_obs_collision: obs_col,
                        rollout: None,
                        cand: i,
                    });
                }
            } else {
                // ---- Normal: hold the command, then the follower, on the true hull ----
                let ro = {
                    let mb = self.map.as_ref().map(|m| m.bind());
                    let map = mb.as_deref().filter(|m| m.is_built());
                    self.rollout(map, &route, cand_rudder, cand_throttle, candidates[i].hold, candidates[i].aim, follow_throttle)
                };
                if ro.points.len() < 2 {
                    steering_short_arc_rejects += 1;
                    continue;
                }
                steering_candidates_simulated += 1;
                steering_arc_points_simulated += ro.points.len() as i32;
                if ro.hit_t.is_finite() {
                    steering_terrain_rejects += 1;
                    self.steer_rejects.0 += 1;
                    if blocked.as_ref().is_none_or(|b| ro.hit_t > b.1 || (ro.hit_t == b.1 && ro.min_sdf > b.2)) {
                        blocked = Some((i, ro.hit_t, ro.min_sdf, ro.points));
                    }
                    continue;
                }
                let arc = &ro.points;
                let mut nav_score = ro.cost;
                if ro.rams > 0 {
                    nav_score += RAM_TIER_S;
                    self.steer_rejects.1 += 1;
                }

                if has_heading_weight {
                    let mut heading_align_time = f32::INFINITY;
                    for hpt in arc {
                        let to_hvp = heading_vp - hpt.position;
                        if to_hvp.length() > 1.0 {
                            let desired_h = to_hvp.x.atan2(to_hvp.y);
                            if angle_difference(hpt.heading, desired_h).abs() < HEADING_ALIGN_THRESH {
                                heading_align_time = hpt.time;
                                break;
                            }
                        }
                    }
                    if heading_align_time == f32::INFINITY {
                        let last = arc.last().unwrap();
                        let to_hvp = heading_vp - last.position;
                        let h_err = if to_hvp.length() > 1.0 {
                            angle_difference(last.heading, to_hvp.x.atan2(to_hvp.y)).abs()
                        } else {
                            0.0
                        };
                        heading_align_time = last.time + (h_err / (PI as f32)) * 60.0;
                    }
                    nav_score = lerp_f(nav_score, heading_align_time, self.target.heading_weight);
                }
                if self.target.forbid_reverse && cand_throttle < 0 && !torpedoes_present {
                    nav_score += FORBID_REVERSE_PENALTY_S;
                }
                if self.out_throttle != 0 && (cand_throttle < 0) != (self.out_throttle < 0) {
                    nav_score += if self.engine_commit_timer > 0.0 { ENGINE_COMMIT_PENALTY_S } else { THROTTLE_FLIP_PENALTY_S };
                }

                let mut obs_col = false;
                let obs_info = self.check_arc_obstacles_detailed(arc);
                if obs_info.has_collision && !obs_info.is_torpedo {
                    let to_obs = obs_info.obstacle_position - self.state.position;
                    if to_obs.length() > 0.1 && our_fwd.dot(to_obs.normalized()) > 0.3 {
                        let urgency = (10.0 / obs_info.time_to_collision.max(1.0)).min(1.0);
                        nav_score += urgency * 60.0;
                        obs_col = true;
                    }
                }

                let threats = self.score_arc_torpedo_threat(arc, self.throttle_to_speed(follow_throttle));

                if sdf_here >= soft_clearance && ro.min_sdf < soft_clearance {
                    let pen_t = 1.0
                        - clamp_f(
                            (ro.min_sdf - hard_clearance) / (soft_clearance - hard_clearance).max(1.0),
                            0.0,
                            1.0,
                        );
                    nav_score += pen_t * SOFT_TERRAIN_PENALTY;
                }

                if pass_data.len() < MAX_PASS_ENTRIES {
                    pass_data.push(PassEntry {
                        rudder: cand_rudder,
                        throttle: cand_throttle,
                        nav_score,
                        threats,
                        any_obs_collision: obs_col,
                        rollout: Some((ro.points, ro.commit_t, if ro.touch0 { 0.0 } else { ro.ram_t })),
                        cand: i,
                    });
                }
            }
        }

        // =========================================================
        // Terrain-blocked fallback
        // If every candidate was disqualified by terrain, choose the
        // one whose arc reaches the highest minimum SDF.
        // =========================================================
        if pass_data.is_empty() && blocked.is_some() {
            // Every plan meets land; take the one that meets it last.
            let (i, _, _, points) = blocked.unwrap();
            self.steer_why = "blocked";
            result.rudder = sense_rudder(self.state.current_speed, candidates[i].throttle, candidates[i].rudder);
            result.throttle = candidates[i].throttle;
            result.collision_imminent = true;
            result.scored = true;
            let t = points.last().map_or(0.0, |p| p.time);
            self.winning_arc_inputs = self.arc_inputs(result.rudder, result.throttle, t);
            self.winning_arc = points;
            self.perf_last_steering_candidates_total = steering_candidates_total;
            self.perf_last_steering_candidates_simulated = steering_candidates_simulated;
            self.perf_last_steering_terrain_rejects = steering_terrain_rejects;
            self.perf_last_steering_short_arc_rejects = steering_short_arc_rejects;
            self.perf_last_steering_arc_points_simulated = steering_arc_points_simulated;
            return result;
        }
        if pass_data.is_empty() {
            self.steer_why = "least_bad";
            let mut least_bad_sdf = f32::NEG_INFINITY;
            for i in 0..n_candidates {
                let arc = self.predict_arc_internal(candidates[i].rudder, candidates[i].throttle, lookahead);
                if arc.is_empty() {
                    continue;
                }
                steering_candidates_simulated += 1;
                steering_arc_points_simulated += arc.len() as i32;
                let mut min_sdf = f32::INFINITY;
                if let Some(map) = self.map.as_ref() {
                    let mb = map.bind();
                    if mb.is_built() {
                        // Every arc shares the start point; counting it ties all arcs moving away.
                        for pt in arc.iter().skip(1) {
                            let sdf = mb.get_distance_impl(pt.position.x, pt.position.y);
                            if sdf < min_sdf {
                                min_sdf = sdf;
                            }
                        }
                    }
                }
                if min_sdf > least_bad_sdf {
                    least_bad_sdf = min_sdf;
                    result.rudder = candidates[i].rudder;
                    result.throttle = candidates[i].throttle;
                    self.set_winning_arc(arc, candidates[i].rudder, candidates[i].throttle);
                }
            }
            result.collision_imminent = true;
            self.perf_last_steering_candidates_total = steering_candidates_total;
            self.perf_last_steering_candidates_simulated = steering_candidates_simulated;
            self.perf_last_steering_terrain_rejects = steering_terrain_rejects;
            self.perf_last_steering_short_arc_rejects = steering_short_arc_rejects;
            self.perf_last_steering_arc_points_simulated = steering_arc_points_simulated;
            return result;
        }

        // =========================================================
        // Selection
        // =========================================================
        // Shells are stance's (behaviour layer). Pure navigation, unless the arc
        // navigation would take eats a torpedo: then torpedo avoidance hard-
        // overrides, ranked lexicographically. Gated on navigation's own arc,
        // not "any candidate is hit", so torpedoes the ship would never steer
        // into do not arm it.
        let mut nav_best_idx: usize = 0;
        let mut best_nav = f32::INFINITY;
        let turning = sense_rudder(self.state.current_speed, self.out_throttle, self.out_rudder);
        for i in 0..pass_data.len() {
            if pass_data[i].any_obs_collision {
                any_collision = true;
            }
            let mut score = pass_data[i].nav_score;
            if turning.abs() > 0.1 && pass_data[i].rudder * turning < -0.01 {
                score += RUDDER_FLIP_PENALTY_S.max(2.0 * self.params.rudder_response_time);
            }
            if score < best_nav {
                best_nav = score;
                nav_best_idx = i;
            }
        }

        self.steer_why = "scored";
        for p in &pass_data {
            let c = if p.throttle < 0 { &mut self.steer_costs.1 } else { &mut self.steer_costs.0 };
            *c = c.min(p.nav_score);
        }
        let nav_best_hit = pass_data[nav_best_idx].threats.torpedo_score > 0.0;

        // Latch through the commitment window.  Mid-dodge, the nav arc goes clean
        // the instant the turn clears the torpedo, and the hit test carries no
        // clearance margin -- releasing there steers back across a torpedo that
        // is now much closer, which re-arms the override, which turns away again.
        let torpedoes_threaten = nav_best_hit || self.dodge_commitment_timer > 0.0;
        self.torpedo_override_active = torpedoes_threaten;

        let mut best_idx: i32 = nav_best_idx as i32;

        if torpedoes_threaten {
            // Lexicographic ranking.  Each key is only consulted when every key
            // before it ties, so navigation cannot buy its way past a torpedo.
            //   1. fewest torpedo hits          (torpedo_score is 100 per hit)
            //   2. latest first impact          (buys another decision cycle)
            //   3. lowest nav score             (get on with the mission)
            let mut best: Option<(f32, f32, f32)> = None;
            for i in 0..pass_data.len() {
                let p = &pass_data[i];

                // Commitment: a candidate that reverses an in-progress dodge is
                // ranked as if it ate one more torpedo.  Half a second of
                // hysteresis is what stops the ship dithering between two
                // symmetric escapes and taking neither.
                let mut torp = p.threats.torpedo_score;
                if self.dodge_committed_rudder != 0.0
                    && p.rudder * self.dodge_committed_rudder < -0.01
                {
                    torp += DODGE_COMMITMENT_BIAS;
                }

                // Negated so that "larger is worse" holds for every key and the
                // whole tuple can be compared with a single <.
                let key = (torp, -p.threats.torpedo_time, p.nav_score);
                let better = match best {
                    None => true,
                    Some(b) => {
                        key.0 < b.0 - 1e-4
                            || ((key.0 - b.0).abs() <= 1e-4
                                && (key.1 < b.1 - 1e-4
                                    || ((key.1 - b.1).abs() <= 1e-4 && key.2 < b.2)))
                    }
                };
                if better {
                    best = Some(key);
                    best_idx = i as i32;
                }
            }
        }

        let sense = pass_data[best_idx as usize].rudder;
        result.throttle = pass_data[best_idx as usize].throttle;
        result.rudder = if pass_data[best_idx as usize].rollout.is_some() { sense_rudder(self.state.current_speed, result.throttle, sense) } else { sense };

        result.scored = true;
        match pass_data[best_idx as usize].rollout.take() {
            Some((points, commit_t, ram_t)) => {
                if ram_t.is_finite() {
                    self.ram_at = self.steer_clock;
                }
                self.winning_arc_inputs = self.arc_inputs(result.rudder, result.throttle, commit_t);
                self.winning_arc = points;
                if !torpedoes_present && !torpedoes_threaten {
                    let ci = pass_data[best_idx as usize].cand;
                    self.steer_cache = Some(SteerCache {
                        choice: SteeringChoice { rudder: sense, collision_imminent: any_collision || result.rudder != desired_rudder || result.throttle != desired_throttle, ..result },
                        at: self.steer_clock,
                        commit_t,
                        ram_t,
                        aim: candidates[ci].aim,
                        follow_throttle,
                        desired_throttle,
                        wp: wp_target,
                        target: self.target.position,
                        target_heading: self.target.heading,
                        hold_radius: self.target.hold_radius,
                        heading_weight: self.target.heading_weight,
                        prefer_reverse: self.target.prefer_reverse,
                        forbid_reverse: self.target.forbid_reverse,
                    });
                }
            }
            None => self.set_winning_arc(self.predict_arc_internal(result.rudder, result.throttle, sim_lookahead), result.rudder, result.throttle),
        }

        result.collision_imminent =
            any_collision || (result.rudder != desired_rudder) || (result.throttle != desired_throttle);

        self.perf_last_steering_candidates_total = steering_candidates_total;
        self.perf_last_steering_candidates_simulated = steering_candidates_simulated;
        self.perf_last_steering_terrain_rejects = steering_terrain_rejects;
        self.perf_last_steering_short_arc_rejects = steering_short_arc_rejects;
        self.perf_last_steering_arc_points_simulated = steering_arc_points_simulated;

        // --- Update dodge commitment ---
        // Commitment is a torpedo-override concept only.  It used to be armed by
        // shell threat too, which meant the ship latched a rudder direction in
        // response to gunfire and then spent the next half second refusing the
        // opposite turn -- part of what made bots freeze under fire.
        if nav_best_hit && (result.rudder - desired_rudder).abs() > 0.1 {
            let rudder_sign = if result.rudder > 0.0 { 1.0 } else { -1.0 };
            if self.dodge_committed_rudder == 0.0 || rudder_sign == self.dodge_committed_rudder {
                self.dodge_committed_rudder = rudder_sign;
                self.dodge_commitment_timer = DODGE_COMMITMENT_DURATION;
            }
        } else if !torpedoes_threaten {
            self.dodge_committed_rudder = 0.0;
            self.dodge_commitment_timer = 0.0;
        }

        result
    }

    fn steer_by_search(&mut self, c: &SearchCtx, desired_rudder: f32, desired_throttle: i32, wp: Vector2) -> Option<SteeringChoice> {
        let map = self.map.clone()?;
        if self.allow_ram {
            self.ensure_rest_table();
        }
        let plan = {
            let mb = map.bind();
            if !mb.is_built() {
                return None;
            }
            self.search_steering(&mb, c)
        };
        let Some(plan) = plan else {
            self.steer_why = "follow";
            let arc = self.predict_arc_internal(desired_rudder, desired_throttle, self.get_lookahead_distance());
            self.set_winning_arc(arc, desired_rudder, desired_throttle);
            self.perf_last_steering_candidates_simulated = 0;
            return Some(SteeringChoice { rudder: desired_rudder, throttle: desired_throttle, collision_imminent: false, scored: false });
        };
        let (rudder, order, forced) = plan.first.unwrap_or((0.0, 0, false));
        let hold = plan.mv.sense != 0 && !forced && plan.commit_t > 0.0;
        if self.trace {
            godot_print!("nav5 t={:.1} goal={:?} want_thr={} pos=({:.0},{:.0}) hdg={:.0} v={:.1} sdf={:.0} -> {} mv={:?} out=({:.2},{},{}) cost={:.0} commit={:.1} ram_t={:.1}",
                self.steer_clock, c.goal, desired_throttle, self.state.position.x, self.state.position.y, self.state.heading.to_degrees(), self.state.velocity.length(),
                c.sdf_here, plan.why, plan.mv, rudder, order, forced, plan.cost, plan.commit_t, plan.ram_t);
        }
        self.steer_why = plan.why;
        self.last_move = Some((plan.mv, self.steer_clock));
        self.steer_rejects = (plan.dropped, plan.ram_paths);
        self.steer_costs = if plan.mv.astern { (f32::INFINITY, plan.cost) } else { (plan.cost, f32::INFINITY) };
        if plan.ram_t.is_finite() {
            self.ram_at = self.steer_clock;
        }
        self.perf_last_steering_candidates_total = plan.segments;
        self.perf_last_steering_candidates_simulated = plan.segments;
        self.perf_last_steering_terrain_rejects = plan.dropped as i32;
        self.perf_last_steering_short_arc_rejects = 0;
        self.perf_last_steering_arc_points_simulated = plan.points.len() as i32;
        let choice = SteeringChoice { rudder, throttle: order, collision_imminent: hold || order != desired_throttle, scored: true };
        self.winning_arc_inputs = self.arc_inputs(rudder, order, plan.commit_t);
        self.winning_arc = plan.points;
        let aim = match c.goal {
            Goal::Stop => {
                self.steer_cache = None;
                return Some(choice);
            }
            Goal::Route => None,
            Goal::Heading(b) => {
                let b = if plan.follow_astern { b + PI as f32 } else { b };
                Some(self.state.position + Vector2::new(b.sin(), b.cos()) * 20000.0)
            }
        };
        let t = &self.target;
        self.steer_cache = Some(SteerCache {
            choice: SteeringChoice { rudder: if hold { plan.mv.sense as f32 } else { rudder }, ..choice },
            at: self.steer_clock,
            commit_t: if hold { plan.commit_t } else { 0.0 },
            ram_t: plan.ram_t,
            aim,
            follow_throttle: plan.follow_order,
            desired_throttle,
            wp,
            target: t.position,
            target_heading: t.heading,
            hold_radius: t.hold_radius,
            heading_weight: t.heading_weight,
            prefer_reverse: t.prefer_reverse,
            forbid_reverse: t.forbid_reverse,
        });
        Some(choice)
    }

    fn plan_still_holds(&self, c: &SteerCache, desired_throttle: i32, wp: Vector2) -> bool {
        let t = &self.target;
        let elapsed = self.steer_clock - c.at;
        if elapsed >= STEER_REUSE_MAX_S.min(c.ram_t)
            || desired_throttle != c.desired_throttle
            || wp.distance_to(c.wp) > STEER_REUSE_TARGET_M
            || t.position.distance_to(c.target) > STEER_REUSE_TARGET_M
            || angle_difference(t.heading, c.target_heading).abs() > STEER_REUSE_DRIFT_RAD
            || (t.hold_radius - c.hold_radius).abs() > STEER_REUSE_TARGET_M
            || (t.heading_weight - c.heading_weight).abs() > 0.05
            || t.prefer_reverse != c.prefer_reverse
            || t.forbid_reverse != c.forbid_reverse
        {
            return false;
        }
        let arc = &self.winning_arc;
        let Some(j) = arc.iter().position(|p| p.time >= elapsed) else { return false };
        let pred = if j == 0 {
            arc[0]
        } else {
            let (a, b) = (arc[j - 1], arc[j]);
            let f = (elapsed - a.time) / (b.time - a.time).max(1e-4);
            ArcPoint { position: a.position.lerp(b.position, f), heading: a.heading + angle_difference(a.heading, b.heading) * f, ..b }
        };
        self.state.position.distance_to(pred.position) <= STEER_REUSE_DRIFT_M.max(0.25 * self.params.ship_beam)
            && angle_difference(self.state.heading, pred.heading).abs() <= STEER_REUSE_DRIFT_RAD
    }


    // ============================================================================
    // Pure pursuit steering
    // ============================================================================

    pub(crate) fn compute_pure_pursuit_rudder(&self) -> f32 {
        let wp = if !self.current_path.waypoints.is_empty()
            && self.current_wp_index < self.current_path.waypoints.len() as i32
        {
            self.current_path.waypoints[self.current_wp_index as usize]
        } else {
            self.target.position
        };

        let to_wp = wp - self.state.position;
        let forward_x = self.state.heading.sin();
        let forward_z = self.state.heading.cos();
        let along = to_wp.x * forward_x + to_wp.y * forward_z;

        if along < 0.0 {
            return self.compute_rudder_to_position(wp, false);
        }

        if to_wp.length_squared() > 1.0 {
            let wp_heading = to_wp.x.atan2(to_wp.y);
            return self.compute_rudder_to_heading(wp_heading, false);
        }
        0.0
    }

    // ============================================================================
    // Direction determination - is the target behind within the reverse zone?
    // ============================================================================

    pub(crate) fn is_target_behind_within_reverse_zone(&self, target_pos: godot::prelude::Vector2) -> bool {
        let to_target = target_pos - self.state.position;
        let forward_x = self.state.heading.sin();
        let forward_z = self.state.heading.cos();
        let along = to_target.x * forward_x + to_target.y * forward_z;
        let dist = to_target.length();

        // Tighter threshold: target must be more than 110 degrees off the bow
        // cos(110 deg) ~= -0.342, so along/dist must be less than that
        // Under way, backing means coasting on for tens of seconds with the rudder set for astern.
        if dist < 1e-6 || self.state.current_speed > self.params.max_speed * 0.25 {
            return false;
        }
        if along / dist >= -0.342 {
            return false;
        }

        // Target is behind - check if it's within 3.0 x turning circle radius
        dist < self.params.turning_circle_radius * 3.0
    }
}

/// Fraction along a->b where it first enters the box |x| <= hx, |y| <= hy.
fn segment_enters_box(a: Vector2, b: Vector2, hx: f32, hy: f32) -> Option<f32> {
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let d = b - a;
    for (p, dp, h) in [(a.x, d.x, hx), (a.y, d.y, hy)] {
        if dp.abs() < 1e-6 {
            if p.abs() > h {
                return None;
            }
            continue;
        }
        let (t0, t1) = ((-h - p) / dp, (h - p) / dp);
        lo = lo.max(t0.min(t1));
        hi = hi.min(t0.max(t1));
        if lo > hi {
            return None;
        }
    }
    Some(lo)
}

#[cfg(test)]
mod torpedo_tests {
    use super::*;

    #[test]
    fn crossing_between_samples_hits() {
        assert!(segment_enters_box(Vector2::new(0.0, -80.0), Vector2::new(0.0, 80.0), 55.0, 6.0).is_some());
        assert!(segment_enters_box(Vector2::new(70.0, -80.0), Vector2::new(70.0, 80.0), 55.0, 6.0).is_none());
        let f = segment_enters_box(Vector2::new(-100.0, 0.0), Vector2::new(100.0, 0.0), 50.0, 6.0).unwrap();
        assert!((f - 0.25).abs() < 1e-6);
    }
}
